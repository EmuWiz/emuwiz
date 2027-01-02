//! `emuwiz-cli cheat-finder`: read-only memory search in a running game.
//!
//! Starts RetroArch in a private scratch session (its own folder, settings
//! copy and bus), never the user's real setup. Nothing is written to game
//! memory, saves, settings or the library database. Asking for help only
//! prints help.

use std::env;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use archivefs_core::cheat_finder::finder::StartFailure;
use archivefs_core::cheat_finder::finder::{
    FinderArgs, FinderRun, Mode, Reply, default_scratch_parent, scratch_parent,
};
use archivefs_core::cheat_finder::lane::LaneSession;
use archivefs_core::cheat_finder::leftovers::{list_leftovers, remove_leftover};
use archivefs_core::cheat_finder::pine::keep::{self as keep, Keeping, describe_kept};
use archivefs_core::cheat_finder::pine::player::{self as pcsx2_player, Pcsx2Start};
use archivefs_core::cheat_finder::pine::session::Pcsx2;
use archivefs_core::cheat_finder::profiles::{self, Basis, Measured, Profile};
use archivefs_core::cheat_finder::retroarch_stdin::FinderEnvironment;
use archivefs_core::cheat_finder::retroarch_stdin::session::FinderProgress;
use archivefs_core::cheat_finder::rpcs3_session;
use archivefs_core::cheat_finder::scratch_cleanup::Discard;
use archivefs_core::cheat_finder::script::{Command, parse_line, parse_script};
use archivefs_core::cheat_finder::standalone::SaveChoice;
use archivefs_core::cheat_finder::standalone::run::{PlayerStart, StandaloneRun};
use archivefs_core::cheat_finder::xemu_session;
use archivefs_core::memory_card_inventory::restore_guard::{ProcScanQuiescence, unix_now};
use archivefs_core::memory_card_manager::restore::Places;
use archivefs_core::save_library::storage::Guard;
use archivefs_core::save_snapshots::tree_restore::safety::FilesystemSpace;

pub(crate) const USAGE: &str = "\
emuwiz-cli cheat-finder <command>

  profiles [--json]                       the machines and cores the finder knows
  probe --profile <id> --content <file>   start, describe memory and frame counting, close
  find  --profile <id> --content <file>   search, typing commands at finder>
        [--script <file>]                 ... or reading them from a file
  leftovers [--scratch-parent <dir>] [--json]
                                          list session folders left by a finder that did
                                          not close (crash, kill), their size, age and
                                          why one is kept; changes nothing
  leftovers --remove <session-...> --token <hex>
                                          remove ONE listed folder; the token must be the
                                          one the listing showed

Options for probe and find:
  --json                 one JSON object per result
  --retroarch <file>     default /usr/games/retroarch
  --core <file>          default /usr/lib/x86_64-linux-gnu/libretro/<core>.so
  --seed-config <file>   a RetroArch config to copy settings from (only read)
  --firmware <file>      a firmware file to copy into scratch (repeatable)
  --from-save <file>     start from a copy of your save (.srm, and the .rtc beside
                         it; repeatable); your file is only read
  --from-state <file>    start from a copy of one RetroArch save state for this game
                         and core, loaded as the game starts; only read
  --scratch-parent <dir> where the session folder goes (default: the EmuWiz cache)
  --blind                diagnostic: use no frame counter, so steps are unverified

PlayStation 2 (--profile playstation-2-pcsx2) runs your own standalone PCSX2
(Flatpak) on a session folder of its own, with copies of your memory cards
and this game's save states; your own files are only read:
  --fresh                start a fresh game instead (none of your saves are read)
  --pcsx2-config <dir>   the PCSX2 settings folder whose memory cards to use (default:
                         the only one found; needed when you have more than one PCSX2)
  --firmware <file>      the BIOS image to copy in (default: the one your settings name)
  --test-display         hide every device from PCSX2 and render in software
  --keep-progress        when you quit, keep the progress made in the session: this game's
                         saves (named with its product code) are merged into your own cards
                         as they are then, each card backed up and verified first, with
                         Undo; saves made elsewhere since the session began stay. Any other
                         changed save, or one your card also changed, waits for your choice
                         (keep-saves) in a recovery copy. Without it nothing is kept

emuwiz-cli cheat-finder keep-saves [--record <file>] [choice]
  Saves a Keep Progress session left waiting. Without --record, lists the
  recoveries; with it, lists their saves. Choices:
  --save <name>          merge this save into your card as it is now (repeatable)
  --all                  merge every waiting save
  --use-session-copy <name>  for a save that changed on your card too: take the
                         session's copy (yours stays in the backup made first)
  --discard              close the recovery and remove its recovery copy (your card is
                         not changed; a copy something else still needs stays)
  --whole-card           last resort: replace your ENTIRE card with the session's;
                         shows what would be lost and needs --replace-entire-card
  --check-version        with probe: after a PCSX2 update, check that Cheat Finder works
                         with the installed version, in a fresh session that reads none
                         of your saves; a pass is remembered for that exact version

Xbox (--profile xbox-xemu) runs your own xemu (the Flatpak when installed) on
a session folder of its own, with copies of your firmware; your hard disk is
only read, and what the session saves can be kept afterwards only if you say so:
  --fresh                start on the xemu project's blank hard disk instead
  --xemu-config <file>   your xemu settings: needed for the Flatpak, or with more than one xemu
  --test-display         controller 1 is the keyboard; no devices; software rendering

PlayStation 3 (--profile playstation-3-rpcs3) runs your own RPCS3 (the Flatpak) in
a session folder of its own: copies of your firmware, licences and this game's saves
(or --fresh for none); the game and your own files are only read. The picture and sound are yours unless you test:
  --test-display         draw on the graphics card, no input devices, no sound
  --test-silent          draw nothing and make no sound

The game file is only read: the finder runs a copy. It never freezes values,
or loads or saves states. On a Spectrum 48K (Fuse), an original Game Boy
(gambatte) or a plain Mega Drive, SNES, PC Engine, Master System or Game Gear
cartridge find session it can change one value at a time while the game is paused (set, restore, undo-write), each
change checked before and read back after; anything changed is put back
before the game closes. Saved cheats (save, saved, apply) are never applied
by themselves. Type help at finder> for the commands.";

type Outcome = Result<(), Box<dyn std::error::Error>>;

/// `keep-saves`: the player's choices for saves a Keep Progress session left
/// waiting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct KeepSaves {
    record: Option<PathBuf>,
    saves: Vec<String>,
    all: bool,
    use_session_copy: Vec<String>,
    discard: bool,
    whole_card: bool,
    /// The saves the player agrees to lose from the card, as listed in the
    /// warning ("none" when there are none).
    replace_entire_card: Option<String>,
}

/// Recovery records, under the cheat store.
const KEPT_PROGRESS: &str = keep::RECORDS;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Parsed {
    Help,
    Profiles {
        json: bool,
    },
    Leftovers {
        json: bool,
        scratch_parent: Option<PathBuf>,
        remove: Option<(String, String)>,
    },
    KeepSaves(KeepSaves),
    Run {
        mode: Mode,
        profile: &'static Profile,
        content: PathBuf,
        script: Option<PathBuf>,
        json: bool,
        retroarch: Option<PathBuf>,
        core: Option<PathBuf>,
        seed_config: Option<PathBuf>,
        firmware: Vec<PathBuf>,
        scratch_parent: Option<PathBuf>,
        blind: bool,
        progress: Option<FinderProgress>,
        standalone: Standalone,
    },
}

/// Options of a standalone-emulator session (PCSX2).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Standalone {
    /// Start a fresh game: none of the player's saves are read.
    fresh: bool,
    /// The player's PCSX2 settings folder (default `~/.config/PCSX2`).
    pcsx2_config: Option<PathBuf>,
    /// Hide every device from the emulator and render in software, for a
    /// session on a test display.
    test_display: bool,
    /// PlayStation 3 test with nothing drawn and no sound.
    test_silent: bool,
    /// The player's xemu settings file (default: the one EmuWiz finds).
    xemu_config: Option<PathBuf>,
    /// Run the compatibility check for the installed emulator build, in a
    /// fresh session, and remember a pass. (xemu needs no option: an
    /// unchecked xemu build is checked as its session starts.)
    check_version: bool,
    /// Keep the session's progress: at quit, this game's saves on the
    /// session's card copies go onto the player's cards (backed up first,
    /// journalled, undoable).
    keep_progress: bool,
}

/// Parses without touching anything. Any `--help`, `-h` or `help` anywhere
/// means help, whatever else is given.
pub(crate) fn parse(args: &[String]) -> Result<Parsed, String> {
    if args.is_empty()
        || args
            .iter()
            .any(|a| matches!(a.as_str(), "--help" | "-h" | "help"))
    {
        return Ok(Parsed::Help);
    }
    let mut json = false;
    let mut blind = false;
    let mut standalone = Standalone::default();
    let mut profile = None;
    let mut content = None;
    let mut script = None;
    let mut retroarch = None;
    let mut core = None;
    let mut seed_config = None;
    let mut firmware = Vec::new();
    let mut from_save = Vec::new();
    let mut from_state = None;
    let mut scratch_parent = None;
    let mut remove = None;
    let mut token = None;
    let mut command = None;
    let mut keep_saves = KeepSaves::default();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let mut value = |name: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match arg.as_str() {
            "--json" => json = true,
            "--blind" => blind = true,
            "--fresh" => standalone.fresh = true,
            "--test-display" => standalone.test_display = true,
            "--check-version" => standalone.check_version = true,
            "--keep-progress" => standalone.keep_progress = true,
            "--record" => keep_saves.record = Some(absolute(&value("--record")?)),
            "--save" => keep_saves.saves.push(value("--save")?),
            "--all" => keep_saves.all = true,
            "--use-session-copy" => keep_saves
                .use_session_copy
                .push(value("--use-session-copy")?),
            "--discard" => keep_saves.discard = true,
            "--whole-card" => keep_saves.whole_card = true,
            "--replace-entire-card" => {
                keep_saves.replace_entire_card = Some(value("--replace-entire-card")?);
            }
            "--pcsx2-config" => standalone.pcsx2_config = Some(absolute(&value("--pcsx2-config")?)),
            "--test-silent" => standalone.test_silent = true,
            "--xemu-config" => standalone.xemu_config = Some(absolute(&value("--xemu-config")?)),
            "--profile" => {
                let id = value("--profile")?;
                profile = Some(profiles::by_id(&id).ok_or_else(|| {
                    format!(
                        "unknown profile {id:?}; known: {}",
                        profiles::PROFILES
                            .iter()
                            .map(|p| p.id)
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?);
            }
            "--content" => content = Some(absolute(&value("--content")?)),
            "--script" => script = Some(absolute(&value("--script")?)),
            "--retroarch" => retroarch = Some(absolute(&value("--retroarch")?)),
            "--core" => core = Some(absolute(&value("--core")?)),
            "--seed-config" => seed_config = Some(absolute(&value("--seed-config")?)),
            "--firmware" => firmware.push(absolute(&value("--firmware")?)),
            "--scratch-parent" => scratch_parent = Some(absolute(&value("--scratch-parent")?)),
            "--from-save" => from_save.push(absolute(&value("--from-save")?)),
            "--from-state" => from_state = Some(absolute(&value("--from-state")?)),
            "--remove" => remove = Some(value("--remove")?),
            "--token" => token = Some(value("--token")?),
            other if other.starts_with('-') => {
                return Err(format!("unknown cheat-finder option {other:?}"));
            }
            other if command.is_none() => command = Some(other.to_string()),
            other => return Err(format!("unexpected {other:?}")),
        }
    }
    if command.as_deref() == Some("keep-saves") {
        let k = &keep_saves;
        let choices = usize::from(!k.saves.is_empty() || k.all)
            + usize::from(k.discard)
            + usize::from(k.whole_card);
        if choices > 1 {
            return Err("choose one of --save/--all, --discard or --whole-card".into());
        }
        if k.record.is_none() && choices > 0 {
            return Err("--record names the recovery to act on".into());
        }
        if k.replace_entire_card.is_some() && !k.whole_card {
            return Err("--replace-entire-card goes with --whole-card".into());
        }
        if !k.use_session_copy.is_empty() && k.saves.is_empty() && !k.all {
            return Err("--use-session-copy goes with --save or --all".into());
        }
        return Ok(Parsed::KeepSaves(keep_saves));
    }
    if keep_saves != KeepSaves::default() {
        return Err(
            "--record, --save, --all, --use-session-copy, --discard, --whole-card and \
                    --replace-entire-card are for keep-saves"
                .into(),
        );
    }
    if command.as_deref() == Some("leftovers") {
        let remove = match (remove, token) {
            (None, None) => None,
            (Some(name), Some(token)) => Some((name, token)),
            _ => return Err("--remove and --token go together".into()),
        };
        return Ok(Parsed::Leftovers {
            json,
            scratch_parent,
            remove,
        });
    }
    if remove.is_some() || token.is_some() {
        return Err("--remove and --token are for leftovers".into());
    }
    let mode = match command.as_deref() {
        Some("profiles") => return Ok(Parsed::Profiles { json }),
        Some("probe") => Mode::Probe,
        Some("find") => Mode::Find,
        Some(other) => return Err(format!("unknown cheat-finder command {other:?}")),
        None => return Err("give a command: profiles, probe, find or leftovers".into()),
    };
    if mode == Mode::Probe && script.is_some() {
        return Err("--script is for find".into());
    }
    let progress = match (from_save.is_empty(), from_state) {
        (true, None) => None,
        (false, None) => Some(FinderProgress::Save(from_save)),
        (true, Some(state)) => Some(FinderProgress::State(state)),
        (false, Some(_)) => {
            return Err("start from a save or from a state, not both".into());
        }
    };
    Ok(Parsed::Run {
        mode,
        profile: profile.ok_or("--profile is required")?,
        content: content.ok_or("--content is required")?,
        script,
        json,
        retroarch,
        core,
        seed_config,
        firmware,
        scratch_parent,
        blind,
        progress,
        standalone,
    })
}

fn absolute(value: &str) -> PathBuf {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        path
    } else {
        env::current_dir().map(|d| d.join(&path)).unwrap_or(path)
    }
}

fn real_file(path: &Path, what: &str) -> Result<(), String> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() => Ok(()),
        _ => Err(format!("{what} {} is not a file", path.display())),
    }
}

/// Never panics: after the terminal is closed (SIGHUP) writes fail, and the
/// close step must still run.
fn print(reply: &Reply, json: bool) {
    let _ = if json {
        writeln!(std::io::stdout(), "{}", reply.json)
    } else {
        writeln!(std::io::stdout(), "{}", reply.text)
    };
}

fn say(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// The signal that asked the finder to stop (0: none). Set only by
/// [`on_stop_signal`], which does nothing else (async-signal-safe). A
/// later signal does not replace the first.
static STOP_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn on_stop_signal(sig: libc::c_int) {
    // A start that is still waiting for the emulator ends now (an atomic store).
    archivefs_core::cheat_finder::standalone::cancel_start();
    let _ = STOP_SIGNAL.compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
}

/// Ctrl+C (SIGINT), Ctrl+\\ (SIGQUIT), a closed terminal (SIGHUP) and SIGTERM
/// no longer end the finder on the spot, which left the session folder and
/// bus behind (F-finder-interrupt): they only set [`STOP_SIGNAL`], and the
/// finder then takes its normal close step (QUIT, at most one SIGTERM to
/// RetroArch, then the scratch folder is discarded or kept as evidence).
/// Further signals change nothing; the close step is bounded.
fn catch_stop_signals() {
    for sig in STOP_SIGNALS {
        // SAFETY: a zeroed sigaction with a handler that only stores to an
        // atomic is valid; sigaction has no other effect on this process.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_stop_signal as extern "C" fn(libc::c_int) as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut action.sa_mask);
            if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
                log::warn!(
                    "cheat finder: cannot catch signal {sig}: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
    }
}

const STOP_SIGNALS: [libc::c_int; 4] = [libc::SIGINT, libc::SIGQUIT, libc::SIGHUP, libc::SIGTERM];

/// The stop request, if any, as the signal's name.
fn stop_requested() -> Option<&'static str> {
    signal_name(STOP_SIGNAL.load(Ordering::SeqCst))
}

fn signal_name(sig: libc::c_int) -> Option<&'static str> {
    match sig {
        libc::SIGINT => Some("Ctrl+C (SIGINT)"),
        libc::SIGQUIT => Some("SIGQUIT"),
        libc::SIGHUP => Some("the terminal closing (SIGHUP)"),
        libc::SIGTERM => Some("SIGTERM"),
        _ => None,
    }
}

fn stopped_by(what: &str) -> String {
    format!(
        "Stopped by {what}. The finder ran its close step; the closing above says what happened."
    )
}

fn measured(m: Measured) -> &'static str {
    match (m.spike, m.adapter) {
        (_, true) => "measured",
        (true, false) => "measured (spike only)",
        _ => "not measured",
    }
}

fn byte_order_text(p: &Profile) -> String {
    match p.byte_order {
        (_, Basis::NotMeasured) => "not measured".to_string(),
        (o, _) => format!("{o:?}").to_lowercase(),
    }
}

/// One profile for `profiles --json`. `support` is the plain status
/// (as before); `not_working_yet` is its own field.
fn profile_json(p: &Profile) -> serde_json::Value {
    serde_json::json!({
        "event": "profile", "id": p.id, "title": p.title, "core": p.core_file,
        "support": p.support.word(), "not_working_yet": p.not_working_yet,
        "byte_order": byte_order_text(p),
        "read": measured(p.capabilities.read),
        "pause": measured(p.capabilities.pause),
        "frame_advance": measured(p.capabilities.frame_advance),
        "refusal": p.find_refusal, "notes": p.notes,
    })
}

fn profiles_out(json: bool) {
    for p in profiles::PROFILES {
        let support = p.status_label();
        let order = byte_order_text(p);
        if json {
            println!("{}", profile_json(p));
        } else {
            println!("{} — {} [{support}]", p.id, p.title);
            println!(
                "  read {}, pause {}, single frames {}, byte order {order}",
                measured(p.capabilities.read),
                measured(p.capabilities.pause),
                measured(p.capabilities.frame_advance)
            );
            if let Some(r) = p.find_refusal {
                println!("  {r}");
            }
        }
    }
}

pub fn run(args: Vec<String>) -> Outcome {
    let parsed = parse(&args).map_err(|e| format!("{e}\n\n{USAGE}"))?;
    let (
        mode,
        profile,
        content,
        script,
        json,
        retroarch,
        core,
        seed_config,
        firmware,
        parent,
        blind,
        progress,
        standalone,
    ) = match parsed {
        Parsed::Help => {
            println!("{USAGE}");
            return Ok(());
        }
        Parsed::Profiles { json } => {
            profiles_out(json);
            return Ok(());
        }
        Parsed::Leftovers {
            json,
            scratch_parent,
            remove,
        } => return leftovers_out(scratch_parent, remove, json),
        Parsed::KeepSaves(choice) => return keep_saves_out(choice),
        Parsed::Run {
            mode,
            profile,
            content,
            script,
            json,
            retroarch,
            core,
            seed_config,
            firmware,
            scratch_parent,
            blind,
            progress,
            standalone,
        } => (
            mode,
            profile,
            content,
            script,
            json,
            retroarch,
            core,
            seed_config,
            firmware,
            scratch_parent,
            blind,
            progress,
            standalone,
        ),
    };
    // A bad script is refused before anything starts.
    let commands = match &script {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .map_err(|e| format!("script {}: {e}", path.display()))?;
            Some(
                parse_script(&text)
                    .map_err(|(line, e)| format!("script {} line {line}: {e}", path.display()))?,
            )
        }
        None => None,
    };
    if profile.id == profiles::XEMU_PROFILE_ID {
        if progress.is_some() || seed_config.is_some() || retroarch.is_some() || core.is_some() {
            return Err("these options are for RetroArch sessions, not xemu".into());
        }
        if !firmware.is_empty() || standalone.pcsx2_config.is_some() {
            return Err("xemu takes its firmware from your own xemu settings".into());
        }
        if standalone.keep_progress {
            return Err("--keep-progress is not available for xemu yet".into());
        }
        let parent = scratch_parent(parent, default_scratch_parent)?;
        catch_stop_signals();
        let run = xemu_session::player::start_for_player(
            content,
            parent,
            &xemu_session::player::XemuStart {
                fresh: standalone.fresh,
                blind,
                test_display: standalone.test_display,
                config: standalone.xemu_config.clone(),
                program_setting: None,
                managed: Vec::new(),
                remembered: None,
                saved_choices: Some(
                    archivefs_core::launch::launch_choice::default_launch_preferences_path()
                        .and_then(|path| {
                            archivefs_core::launch::launch_choice::load_launch_preferences_at(&path)
                        }),
                ),
            },
        );
        return match run {
            Ok(mut run) => {
                if let Some(Ok(said) | Err(said)) = run.session().emulator().check_outcome.take() {
                    say(&said);
                }
                drive(run, mode, commands, json)
            }
            Err(f) => {
                if let Some(closing) = &f.closing {
                    print(closing, json);
                }
                Err(f.reason.into())
            }
        };
    }
    if standalone.xemu_config.is_some() {
        return Err("--xemu-config is for xemu sessions".into());
    }
    if profile.id == profiles::RPCS3_PROFILE_ID {
        if progress.is_some() || seed_config.is_some() || retroarch.is_some() || core.is_some() {
            return Err("these options are for RetroArch sessions, not RPCS3".into());
        }
        if !firmware.is_empty() || standalone.pcsx2_config.is_some() {
            return Err("RPCS3 takes its firmware from your own RPCS3".into());
        }
        if standalone.keep_progress {
            return Err("--keep-progress is not available for RPCS3 yet".into());
        }
        let parent = scratch_parent(parent, default_scratch_parent)?;
        catch_stop_signals();
        say(&format!("This uses {}.", rpcs3_session::player::COPY_NAME));
        if let Ok(look) = rpcs3_session::player::look(&content) {
            if look.update_installed {
                say(rpcs3_session::UPDATE_NOTE);
            }
            if let Some(left) = &look.leftover {
                say(left);
            }
            if look.long_start && !standalone.test_silent {
                say(rpcs3_session::player::FIRST_START_NOTE);
            }
        }
        say(rpcs3_session::OFFLINE_NOTE);
        say("Starting RPCS3 with the game.");
        say("Values found in PS3 games only last for this session.");
        // While the start waits: what it waits for, said as it changes.
        let started = std::sync::atomic::AtomicBool::new(false);
        let run = std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut last = String::new();
                while !started.load(Ordering::SeqCst) {
                    if let Some(status) = archivefs_core::cheat_finder::standalone::start_status()
                        && status.text != last
                    {
                        say(&format!(
                            "{} ({} s so far)",
                            status.text,
                            status.waited.as_secs()
                        ));
                        last = status.text;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
            });
            let run = rpcs3_session::player::start_for_player(
                content,
                parent,
                &rpcs3_session::player::Rpcs3Start {
                    blind,
                    fresh: standalone.fresh,
                    test_graphics: standalone.test_display,
                    test_silent: standalone.test_silent,
                    title_id: None,
                },
            );
            started.store(true, Ordering::SeqCst);
            run
        });
        return match run {
            Ok(run) => drive(run, mode, commands, json),
            Err(f) => {
                if let Some(closing) = &f.closing {
                    print(closing, json);
                }
                Err(f.reason.into())
            }
        };
    }
    if profile.id == profiles::PCSX2_PROFILE_ID {
        if progress.is_some() || seed_config.is_some() || retroarch.is_some() || core.is_some() {
            return Err("these options are for RetroArch sessions, not PCSX2".into());
        }
        let parent = scratch_parent(parent, default_scratch_parent)?;
        catch_stop_signals();
        let run = pcsx2_run(content, firmware, parent, blind, &standalone);
        return match run {
            Ok(run) => drive(run, mode, commands, json),
            Err(f) => {
                if let Some(closing) = &f.closing {
                    print(closing, json);
                }
                Err(f.reason.into())
            }
        };
    }
    if standalone != Standalone::default() {
        return Err(
            "--fresh, --pcsx2-config, --test-display, --test-silent and --check-version are \
             for PCSX2, xemu and RPCS3 sessions"
                .into(),
        );
    }
    let retroarch = retroarch.unwrap_or_else(|| PathBuf::from("/usr/games/retroarch"));
    let core = core.unwrap_or_else(|| {
        PathBuf::from(format!(
            "/usr/lib/x86_64-linux-gnu/libretro/{}.so",
            profile.core_file
        ))
    });
    real_file(&retroarch, "RetroArch")?;
    real_file(&core, "core")?;
    let parent = scratch_parent(parent, default_scratch_parent)?;
    let environment = FinderEnvironment::from_process();
    catch_stop_signals();
    let run = match FinderRun::start(FinderArgs {
        profile,
        mode,
        retroarch,
        core,
        content,
        seed_config,
        firmware,
        scratch_parent: parent,
        environment,
        blind,
        // RetroArch's last output on a start failure: only with --debug.
        diagnostics: log::log_enabled!(log::Level::Debug),
        // Kept on disk whenever a session fails (the closing says where).
        kept_logs: archivefs_core::cheat_finder::kept_log::default_kept_logs_dir(),
        progress,
    }) {
        Ok(r) => r,
        Err(f) => {
            if let Some(closing) = &f.closing {
                print(closing, json);
            }
            if let Some(tail) = &f.diagnostics {
                say(tail);
            }
            return Err(f.reason.into());
        }
    };
    drive(run, mode, commands, json)
}

/// Runs a started session to its end: the script's commands or typed
/// ones, then the close. The same for every kind of session.
fn drive<S: LaneSession>(
    mut run: S,
    mode: Mode,
    commands: Option<Vec<(usize, Command)>>,
    json: bool,
) -> Outcome {
    print(&run.started(), json);
    if mode == Mode::Find && stop_requested().is_none() {
        match commands {
            Some(commands) => {
                for (line, cmd) in commands {
                    if stop_requested().is_some() {
                        break;
                    }
                    if !json {
                        let _ = writeln!(std::io::stdout(), "finder> {}", describe(&cmd));
                    }
                    if cmd == Command::Quit {
                        break;
                    }
                    match run.run(&cmd) {
                        Ok(reply) => print(&reply, json),
                        Err(e) => {
                            // A script stops at its first failed command.
                            let closing = run.close();
                            print(&closing, json);
                            return Err(format!("script line {line}: {e}").into());
                        }
                    }
                }
            }
            None => interactive(&mut run, json),
        }
    }
    if let Some(what) = stop_requested() {
        say("Stopping: closing the game window and cleaning up…");
        print(&run.close(), json);
        return Err(stopped_by(what).into());
    }
    print(&run.close(), json);
    Ok(())
}

/// Starts a Cheat Finder session on the player's own standalone PCSX2.
fn pcsx2_run(
    content: PathBuf,
    firmware: Vec<PathBuf>,
    parent: PathBuf,
    blind: bool,
    options: &Standalone,
) -> Result<StandaloneRun<Pcsx2>, StartFailure> {
    let bios = match firmware.as_slice() {
        [] => None,
        [one] => Some(one.clone()),
        _ => {
            return Err(StartFailure {
                reason: "give one --firmware file (the BIOS image) for PCSX2".into(),
                closing: None,
                diagnostics: None,
                kept_log: None,
            });
        }
    };
    pcsx2_player::start_for_player(
        content,
        parent,
        &Pcsx2Start {
            player: PlayerStart {
                saves: if options.fresh {
                    SaveChoice::Fresh
                } else {
                    SaveChoice::PlayersCopies
                },
                keep_progress: options.keep_progress,
                blind,
            },
            check_version: options.check_version,
            test_display: options.test_display,
            config: options.pcsx2_config.clone(),
            bios,
            how_to_check: "run: emuwiz-cli cheat-finder probe --profile playstation-2-pcsx2 \
                           --content <game> --check-version"
                .into(),
        },
    )
}

/// A recovery record named on the command line: a plain file directly in
/// the recovery folder.
fn recovery_record(records: &Path, given: &Path) -> Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(given).map_err(|e| format!("{}: {e}", given.display()))?;
    let records =
        std::fs::canonicalize(records).map_err(|e| format!("{}: {e}", records.display()))?;
    let parent = given
        .parent()
        .map(std::fs::canonicalize)
        .transpose()
        .ok()
        .flatten();
    if !meta.is_file() || parent.as_deref() != Some(records.as_path()) {
        return Err(format!(
            "{} is not a recovery record in {}",
            given.display(),
            records.display()
        ));
    }
    Ok(given.to_path_buf())
}

/// Session folders kept because their card could not be read in full, as
/// lines for the recovery list. Read-only except for offering readable
/// leftovers, as `leftovers` does.
fn preserved_session_cards() -> Vec<String> {
    let Ok(Some(parent)) = leftovers_parent(None) else {
        return Vec::new();
    };
    pcsx2_player::preserved_session_cards(&parent)
        .into_iter()
        .map(|(folder, why)| format!("  {}: {why}", folder.display()))
        .collect()
}

fn keep_saves_out(choice: KeepSaves) -> Outcome {
    let records = StandaloneRun::<Pcsx2>::default_store()?.join(KEPT_PROGRESS);
    let Some(given) = &choice.record else {
        let mut found = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&records) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "json")
                    && let Ok(recovery) = keep::load_recovery(&path)
                    && !recovery.remaining().is_empty()
                {
                    found.push(format!(
                        "  {}: {} save(s) for {} waiting, from {}",
                        path.display(),
                        recovery.remaining().len(),
                        recovery.card.display(),
                        recovery.serial
                    ));
                }
            }
        }
        found.sort();
        let preserved = preserved_session_cards();
        say(&if found.is_empty() && preserved.is_empty() {
            "No Keep Progress saves are waiting.".to_string()
        } else {
            let mut text = if found.is_empty() {
                "No Keep Progress saves are waiting for your choice.".to_string()
            } else {
                format!("Saves waiting for your choice:\n{}", found.join("\n"))
            };
            if !preserved.is_empty() {
                text.push_str(&format!(
                    "\nSession cards kept because they could not be read in full (nothing was \
                     written to your card; nothing here is deleted by EmuWiz):\n{}",
                    preserved.join("\n")
                ));
            }
            text
        });
        return Ok(());
    };
    let record = recovery_record(&records, given)?;
    let guard = Guard::default();
    let observer = ProcScanQuiescence::new();
    let places = Places::standard()?;
    let now = unix_now();
    let space = FilesystemSpace;
    let keep_automatic = keep::keep_setting();
    let keeping = |work: &Path| Keeping {
        serial: String::new(),
        work: work.to_path_buf(),
        card_backups: places.backups.clone(),
        journals: places.journals.clone(),
        records: records.clone(),
        guard: &guard,
        quiescence: &observer,
        space: &space,
        keep_automatic,
        unix_seconds: now,
    };
    if choice.discard {
        // The command is the confirmation; it says what it removed.
        say(&keep::discard(&record, &keeping(&records))?);
        return Ok(());
    }
    if choice.whole_card {
        let losses = keep::whole_card_losses(&record)?;
        let listed = if losses.is_empty() {
            "none".to_string()
        } else {
            losses.join(",")
        };
        if choice.replace_entire_card.as_deref() != Some(listed.as_str()) {
            let lost = if losses.is_empty() {
                "No save on it now would be lost.".to_string()
            } else {
                format!(
                    "These saves on it now would be taken off (kept only in the backup made \
                     first): {}.",
                    losses.join(", ")
                )
            };
            return Err(format!(
                "Last resort, not done: this replaces your ENTIRE memory card with the session's \
                 card. {lost} Recovering single saves (--save) keeps everything else. To replace \
                 the whole card anyway, add --replace-entire-card {listed}"
            )
            .into());
        }
        let kept = keep::with_work_folder(&records, now, |work| {
            keep::replace_whole_card(&record, &losses, &keeping(work))
        });
        let kept = kept?;
        say(&format!(
            "The whole card was replaced. {} {}",
            describe_kept(&kept),
            kept.note.unwrap_or_default()
        ));
        return Ok(());
    }
    let (recovery, list) = keep::recoverable(&record)?;
    let names: Vec<String> = if choice.all {
        list.iter()
            .filter(|r| !r.already_there)
            .map(|r| r.save.name.clone())
            .collect()
    } else {
        choice.saves.clone()
    };
    if names.is_empty() {
        if list.is_empty() {
            say("Nothing is waiting in this recovery.");
            return Ok(());
        }
        let lines: Vec<String> = list
            .iter()
            .map(|r| {
                let mut line = format!("  {}", r.save.words(&recovery.serial, r.conflict));
                if r.already_there {
                    line.push_str(" [already on your card]");
                }
                line
            })
            .collect();
        say(&format!(
            "Saves from the session that can be merged into {} as it is now (nothing else on \
             it changes):\n{}\nRecover with --save <name> (repeatable) or --all. A save that \
             changed on your card too needs --use-session-copy <name> to replace your card's \
             copy. --discard closes this recovery; --whole-card is the last resort.",
            recovery.card.display(),
            lines.join("\n")
        ));
        return Ok(());
    }
    let kept = keep::with_work_folder(&records, now, |work| {
        keep::recover_saves(&record, &names, &choice.use_session_copy, &keeping(work))
    });
    let kept = kept?;
    say(&describe_kept(&kept));
    let left = keep::load_recovery(&record)?.remaining().len();
    say(&if left == 0 {
        format!(
            "Every waiting save is recovered. {}",
            kept.note.unwrap_or_default()
        )
    } else {
        format!("{left} save(s) still wait in this recovery.")
    });
    Ok(())
}

/// The scratch parent: a given one exactly as given (never resolved through
/// links; the core refuses it if it is not its own real path), the default
/// as its real path. The default is not created.
fn leftovers_parent(given: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
    if let Some(p) = given {
        return match std::fs::symlink_metadata(&p) {
            Ok(_) => Ok(Some(p)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", p.display())),
        };
    }
    let path = default_scratch_parent()?;
    match std::fs::canonicalize(&path) {
        Ok(real) => Ok(Some(real)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn size_text(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 20 => format!("{:.1} MiB", b as f64 / f64::from(1 << 20)),
        b if b >= 1 << 10 => format!("{:.0} KiB", b as f64 / 1024.0),
        b => format!("{b} bytes"),
    }
}

fn age_text(age: std::time::Duration) -> String {
    match age.as_secs() {
        s if s >= 2 * 86400 => format!("{} days ago", s / 86400),
        s if s >= 7200 => format!("{} hours ago", s / 3600),
        s => format!("{} minutes ago", s / 60),
    }
}

fn leftovers_out(given: Option<PathBuf>, remove: Option<(String, String)>, json: bool) -> Outcome {
    let Some(parent) = leftovers_parent(given)? else {
        say("No Cheat Finder scratch folder exists yet, so nothing was left behind.");
        return Ok(());
    };
    if let Some((name, token)) = remove {
        return match remove_leftover(&parent, &name, &token)? {
            Discard::Removed { files, bytes, .. } => {
                say(&format!(
                    "Removed {name} ({files} files, {}).",
                    size_text(bytes)
                ));
                Ok(())
            }
            Discard::Kept { reason, .. } => Err(format!("Kept {name}: {reason}").into()),
            Discard::PartlyRemoved { reason, .. } => {
                Err(format!("{name} was only partly removed: {reason}").into())
            }
        };
    }
    // A session that was keeping progress and never reached its close: its
    // saves are put with those waiting for a decision before anything is
    // listed for removal. No card is written.
    if let (Ok(places), Ok(records)) = (Places::standard(), keep::default_records_dir()) {
        for said in pcsx2_player::offer_leftover_progress(&parent, &places, &records) {
            if !json {
                say(&said);
            }
        }
    }
    let listing = list_leftovers(&parent)?;
    if json {
        let left: Vec<_> = listing
            .leftovers
            .iter()
            .map(|l| {
                serde_json::json!({
                    "name": l.name, "folder": l.folder, "token": l.token,
                    "files": l.counts.files, "bytes": l.counts.bytes,
                    "age_seconds": l.age.as_secs(),
                })
            })
            .collect();
        let kept: Vec<_> = listing
            .kept
            .iter()
            .map(|k| {
                serde_json::json!({
                    "name": k.name, "status": k.status.words(), "reason": k.reason,
                    "files": k.counts.map(|c| c.files), "bytes": k.counts.map(|c| c.bytes),
                    "age_seconds": k.age.map(|a| a.as_secs()),
                    "uncheckable": k.uncheckable,
                })
            })
            .collect();
        let _ = writeln!(
            std::io::stdout(),
            "{}",
            serde_json::json!({"parent": parent, "leftovers": left, "kept": kept})
        );
        return Ok(());
    }
    let mut out = std::io::stdout();
    if listing.leftovers.is_empty() {
        let _ = writeln!(out, "No leftover session folders in {}.", parent.display());
    } else {
        let _ = writeln!(
            out,
            "Leftover session folders in {} (nothing is removed unless you ask):",
            parent.display()
        );
        for l in &listing.leftovers {
            let _ = writeln!(
                out,
                "  {}  {} files, {}, last changed {}\n    remove it with: emuwiz-cli cheat-finder leftovers --remove {} --token {}",
                l.name,
                l.counts.files,
                size_text(l.counts.bytes),
                age_text(l.age),
                l.name,
                l.token
            );
        }
    }
    for k in &listing.kept {
        let size = match (&k.counts, k.age) {
            (Some(c), Some(age)) => format!(
                "  {} files, {}, last changed {}",
                c.files,
                size_text(c.bytes),
                age_text(age)
            ),
            _ => String::new(),
        };
        let _ = writeln!(
            out,
            "  kept: {}{size}\n    {}: {}",
            k.name,
            k.status.words(),
            k.reason
        );
    }
    if listing.kept.iter().any(|k| k.uncheckable) {
        let program = std::env::current_exe().unwrap_or_else(|_| "emuwiz-cli".into());
        let _ = writeln!(out, "{}", maintenance_help(&program, &parent));
    }
    Ok(())
}

/// How to let the same checks look at every process. Nothing is skipped:
/// the program still runs as this user, with two rights to read more.
fn maintenance_help(program: &Path, parent: &Path) -> String {
    let quoted = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
    format!(
        "\nSome programs do not let others look at them, so whether they use a folder is not known.\n\
         To find out, close Cheat Finder and RetroArch, then run this in a terminal. It asks for\n\
         your password and repeats every check, as you, with the right to look at all programs.\n\
         A folder that is in use, or still cannot be checked, is kept.\n\
         \n  sudo setpriv --reuid=$(id -u) --regid=$(id -g) --init-groups \\\n    \
         --bounding-set=-all,+sys_ptrace,+dac_read_search \\\n    \
         --inh-caps=-all,+sys_ptrace,+dac_read_search \\\n    \
         --ambient-caps=-all,+sys_ptrace,+dac_read_search \\\n    \
         {} cheat-finder leftovers --scratch-parent {}\n\
         \nFor a folder it then lists, add --remove and --token as shown to that same command.",
        quoted(program),
        quoted(parent)
    )
}

fn describe(cmd: &Command) -> String {
    format!("{cmd:?}").to_lowercase()
}

/// Lines typed at `finder>`, read on their own thread so that a stop signal,
/// or RetroArch ending by itself, is noticed within [`STOP_POLL`] even while
/// nothing is typed. `None` ends
/// input (end of file or a read error).
fn typed_lines() -> mpsc::Receiver<Option<String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        loop {
            let mut line = String::new();
            let got = match stdin.lock().read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(line),
            };
            let end = got.is_none();
            if tx.send(got).is_err() || end {
                break;
            }
        }
    });
    rx
}

const STOP_POLL: Duration = Duration::from_millis(100);

fn interactive<S: LaneSession>(run: &mut S, json: bool) {
    let lines = typed_lines();
    let mut ty = None;
    loop {
        let _ = write!(std::io::stdout(), "finder> ");
        let _ = std::io::stdout().flush();
        let line = loop {
            if stop_requested().is_some() {
                return;
            }
            // RetroArch ended by itself (the game window was closed, or it
            // crashed): close now, so the closing reports it and cleans up,
            // instead of waiting for the next typed command. Sends nothing.
            if run.child_exited() {
                say("The game has stopped running; closing the session.");
                return;
            }
            // W3: a held value is written again between lines, never
            // while a command runs.
            let wait = run.tick_due().map_or(STOP_POLL, |d| d.min(STOP_POLL));
            match lines.recv_timeout(wait) {
                Ok(line) => break line,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some(notice) = run.tick() {
                        say("");
                        print(&notice, json);
                        let _ = write!(std::io::stdout(), "finder> ");
                        let _ = std::io::stdout().flush();
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            }
        };
        let Some(line) = line else { break };
        match parse_line(&line, ty) {
            Ok(None) => {}
            Ok(Some(Command::Quit)) => break,
            Ok(Some(cmd)) => match run.run(&cmd) {
                Ok(reply) => {
                    if let Command::Start { ty: t, .. } = cmd {
                        ty = Some(t);
                    }
                    print(&reply, json);
                }
                Err(e) => say(&e.to_string()),
            },
            Err(e) => say(&e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Parsed, String> {
        parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn the_maintenance_command_stays_this_user_and_only_gains_reading() {
        let help = maintenance_help(Path::new("/opt/e w/emuwiz-cli"), Path::new("/c/it's"));
        assert!(help.contains("--reuid=$(id -u)") && help.contains("--bounding-set=-all,"));
        for right in help.split(',').flat_map(|p| p.split_whitespace()) {
            assert!(
                !right.starts_with('+') || ["+sys_ptrace", "+dac_read_search"].contains(&right),
                "{right}"
            );
        }
        assert!(help.contains("'/opt/e w/emuwiz-cli' cheat-finder leftovers"));
        assert!(help.contains(r"--scratch-parent '/c/it'\''s'"));
        assert!(!help.contains("force"));
    }

    #[test]
    fn leftovers_lists_by_default_and_removal_needs_name_and_token() {
        assert_eq!(
            p(&["leftovers"]),
            Ok(Parsed::Leftovers {
                json: false,
                scratch_parent: None,
                remove: None
            })
        );
        let t = "a".repeat(32);
        assert_eq!(
            p(&[
                "leftovers",
                "--remove",
                "session-0123456789abcdef",
                "--token",
                &t
            ]),
            Ok(Parsed::Leftovers {
                json: false,
                scratch_parent: None,
                remove: Some(("session-0123456789abcdef".into(), t.clone()))
            })
        );
        assert!(p(&["leftovers", "--remove", "session-0123456789abcdef"]).is_err());
        assert!(p(&["leftovers", "--token", &t]).is_err());
        assert!(p(&["profiles", "--remove", "x", "--token", &t]).is_err());
    }

    #[test]
    fn keep_saves_takes_one_choice_and_the_whole_card_only_with_its_confirmation() {
        assert_eq!(
            p(&["keep-saves"]),
            Ok(Parsed::KeepSaves(KeepSaves::default()))
        );
        let Ok(Parsed::KeepSaves(k)) = p(&[
            "keep-saves",
            "--record",
            "/r/1.json",
            "--save",
            "A",
            "--save",
            "B",
            "--use-session-copy",
            "B",
        ]) else {
            panic!("keep-saves with saves");
        };
        assert_eq!(k.saves, ["A", "B"]);
        assert_eq!(k.use_session_copy, ["B"]);
        assert_eq!(k.record, Some(PathBuf::from("/r/1.json")));
        for refused in [
            &["keep-saves", "--save", "A"][..],
            &["keep-saves", "--record", "/r", "--all", "--discard"],
            &[
                "keep-saves",
                "--record",
                "/r",
                "--replace-entire-card",
                "none",
            ],
            &["keep-saves", "--record", "/r", "--use-session-copy", "A"],
            &["find", "--save", "A"],
        ] {
            assert!(p(refused).is_err(), "{refused:?}");
        }
        assert!(
            p(&[
                "keep-saves",
                "--record",
                "/r",
                "--whole-card",
                "--replace-entire-card",
                "none"
            ])
            .is_ok()
        );
    }

    #[test]
    fn every_caught_stop_signal_has_a_name_and_others_do_not() {
        for sig in STOP_SIGNALS {
            assert!(signal_name(sig).is_some(), "{sig}");
        }
        assert_eq!(signal_name(0), None);
        assert_eq!(signal_name(libc::SIGUSR1), None);
        assert!(stopped_by("Ctrl+C (SIGINT)").contains("close step"));
    }

    #[test]
    fn help_anywhere_only_prints_help() {
        for args in [
            &[][..],
            &["--help"],
            &["-h"],
            &["help"],
            &["find", "--help"],
            &[
                "probe",
                "--profile",
                "spectrum-48k-fuse",
                "--content",
                "/g.tzx",
                "-h",
            ],
            &["find", "--profile", "no-such", "help"],
            &["--bogus", "--help"],
        ] {
            assert_eq!(p(args), Ok(Parsed::Help), "{args:?}");
        }
    }

    #[test]
    fn find_and_probe_need_a_profile_and_content() {
        assert!(
            p(&["find", "--content", "/g.tzx"])
                .unwrap_err()
                .contains("--profile")
        );
        assert!(
            p(&["find", "--profile", "spectrum-48k-fuse"])
                .unwrap_err()
                .contains("--content")
        );
        assert!(
            p(&["find", "--profile", "game_boy_advance", "--content", "/g"])
                .unwrap_err()
                .contains("unknown profile")
        );
        assert!(
            p(&[
                "probe",
                "--profile",
                "spectrum-48k-fuse",
                "--content",
                "/g",
                "--script",
                "/s"
            ])
            .is_err()
        );
        assert!(
            p(&["poke"])
                .unwrap_err()
                .contains("unknown cheat-finder command")
        );
    }

    /// Owner 2026-12-02: a finder session can start from the player's own
    /// save or state; a new game is the default, and both at once is refused.
    #[test]
    fn a_session_starts_from_a_save_a_state_or_a_new_game() {
        let base = [
            "find",
            "--profile",
            "game-boy-gambatte",
            "--content",
            "/g/red.gb",
        ];
        let progress = |extra: &[&str]| {
            let mut all = base.to_vec();
            all.extend_from_slice(extra);
            match p(&all) {
                Ok(Parsed::Run { progress, .. }) => Ok(progress),
                Ok(other) => panic!("{other:?}"),
                Err(e) => Err(e),
            }
        };
        assert_eq!(progress(&[]), Ok(None));
        assert_eq!(
            progress(&["--from-save", "/s/red.srm", "--from-save", "/s/red.rtc"]),
            Ok(Some(FinderProgress::Save(vec![
                PathBuf::from("/s/red.srm"),
                PathBuf::from("/s/red.rtc")
            ])))
        );
        assert_eq!(
            progress(&["--from-state", "/s/red.state1"]),
            Ok(Some(FinderProgress::State(PathBuf::from("/s/red.state1"))))
        );
        assert!(
            progress(&["--from-save", "/s/red.srm", "--from-state", "/s/red.state"])
                .unwrap_err()
                .contains("not both")
        );
    }

    #[test]
    fn blind_is_off_unless_asked_for() {
        let base = [
            "find",
            "--profile",
            "spectrum-48k-fuse",
            "--content",
            "/g.tzx",
        ];
        match p(&base).unwrap() {
            Parsed::Run { blind, mode, .. } => {
                assert!(!blind);
                assert_eq!(mode, Mode::Find);
            }
            other => panic!("{other:?}"),
        }
        let mut with = base.to_vec();
        with.push("--blind");
        assert!(matches!(p(&with).unwrap(), Parsed::Run { blind: true, .. }));
    }

    #[test]
    fn profiles_lists_without_starting_anything() {
        assert_eq!(
            p(&["profiles", "--json"]),
            Ok(Parsed::Profiles { json: true })
        );
    }

    #[test]
    fn profiles_json_keeps_the_plain_status_and_says_not_working_yet_apart() {
        let by = |id| profile_json(profiles::by_id(id).unwrap());
        let mgba = by("game-boy-mgba");
        assert_eq!(mgba["support"], "probe only");
        assert_eq!(mgba["not_working_yet"], true);
        let spectrum = by("spectrum-48k-fuse");
        assert_eq!(spectrum["support"], "supported");
        assert_eq!(spectrum["not_working_yet"], false);
        for p in profiles::PROFILES {
            assert_eq!(profile_json(p)["support"], p.support.word(), "{}", p.id);
        }
    }

    #[test]
    fn the_default_scratch_parent_may_run_through_a_link() {
        use archivefs_core::cheat_finder::scratch_cleanup::ScratchFolder;
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let real_root = std::fs::canonicalize(root.path()).unwrap();
        std::fs::set_permissions(&real_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cache = real_root.join("real-cache");
        std::fs::create_dir(&cache).unwrap();
        let link = real_root.join("cache-link");
        std::os::unix::fs::symlink(&cache, &link).unwrap();
        let wanted = link.join("emuwiz").join("cheat-finder");
        let resolved = scratch_parent(None, || Ok(wanted.clone())).unwrap();
        assert_eq!(resolved, cache.join("emuwiz").join("cheat-finder"));
        let mode = std::fs::metadata(&resolved).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let s = ScratchFolder::create(&resolved).expect("the resolved default is accepted");
        assert!(s.folder().starts_with(&resolved));
        drop(s);
    }

    #[test]
    fn a_given_scratch_parent_through_a_link_is_refused() {
        use archivefs_core::cheat_finder::scratch_cleanup::ScratchFolder;
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let real_root = std::fs::canonicalize(root.path()).unwrap();
        std::fs::set_permissions(&real_root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let target = real_root.join("target");
        std::fs::create_dir(&target).unwrap();
        let inner = target.join("inner");
        std::fs::create_dir(&inner).unwrap();
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink(&target, real_root.join("link")).unwrap();
        let given = real_root.join("link").join("inner");
        let used = scratch_parent(Some(given.clone()), || panic!("default not used")).unwrap();
        assert_eq!(used, given, "a given path is never resolved");
        let err = ScratchFolder::create(&used).unwrap_err();
        assert!(err.contains("not its real path"), "{err}");
        assert_eq!(
            std::fs::read_dir(&inner).unwrap().count(),
            0,
            "nothing created"
        );
        // A given path that does not exist is not created.
        let missing = real_root.join("missing");
        assert_eq!(
            scratch_parent(Some(missing.clone()), || unreachable!()).unwrap(),
            missing
        );
        assert!(!missing.exists());
    }
}
